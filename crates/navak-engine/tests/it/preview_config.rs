use super::common::TestEnv;
use navak_core::model::SessionId;
use navak_ipc::{ClientError, ErrorCode, PreviewConfigReply as Reply, PreviewEntry, PreviewSource};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_session_sees_only_its_stored_project_directory() {
    let mut env = TestEnv::new("preview-config");
    env.start_engine().await;
    let owner = env.client_named("navak-app").await;
    let mut ids = Vec::new();
    for (name, port) in [("desk", 4321), ("worker", 4747)] {
        let root = env.home().join(name);
        std::fs::create_dir_all(root.join(".navak")).unwrap();
        std::fs::write(
            root.join(".navak/launch.toml"),
            format!("[[server]]\nname='{name}'\ncommand='fixture-never-execute'\nport={port}\n"),
        )
        .unwrap();
        let mut new = env.new_session();
        new.cwd = root.display().to_string();
        ids.push((owner.create_session(new).await.unwrap().id, name, port));
    }
    for (id, name, port) in ids.into_iter().rev() {
        let reply = owner.preview_config(id).await.unwrap();
        assert!(
            matches!(reply, Reply::Found {source:PreviewSource::NavakToml,entries,truncated:false}
            if matches!(entries.as_slice(), [PreviewEntry::Server {name:display, port:actual, selection:Some(_)}]
                if display == name && *actual == port))
        );
    }
    assert!(
        matches!(owner.preview_config(SessionId("missing-selected-session".into())).await,
        Err(ClientError::Rpc(error)) if error.code == ErrorCode::NotFound)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn preview_review_revalidates_the_session_and_port_and_enqueues_one_masked_card() {
    use super::common::next_event;
    use navak_ipc::{Event, OutboxState, PreviewReviewRequest};
    let mut env = TestEnv::new("preview-review");
    let project = env.home().join("review-project");
    std::fs::create_dir_all(project.join(".navak")).unwrap();
    let path = project.join(".navak/launch.toml");
    let config = r#"
[[server]]
name = "fixture"
command = "fixture-never-execute"
args = ["", "two words", "--password", "cli-fixture-credential", "bidi\u202econtent\U000e0041"]
port = 4242
env = { API_TOKEN = "ENV_FIXTURE_CREDENTIAL", "ENV_FIXTURE_CREDENTIAL" = "line\nbreak", OTHER = "cli-fixture-credential" }
[[server]]
name = "attached"
url = "http://localhost:4711"
"#;
    std::fs::write(&path, config).unwrap();
    let engine = env.start_engine().await;
    let owner = env.client().await;
    let mut create = env.new_session();
    create.cwd = project.to_string_lossy().into_owned();
    let session = owner.create_session(create.clone()).await.unwrap().id;
    let second = owner.create_session(create).await.unwrap().id;
    let Reply::Found { entries, .. } = owner.preview_config(session.clone()).await.unwrap() else {
        panic!("missing fixture configuration")
    };
    let [
        PreviewEntry::Server {
            selection: Some(token),
            ..
        },
        PreviewEntry::Server {
            selection: None, ..
        },
    ] = entries.as_slice()
    else {
        panic!("only the configured command can be selected")
    };
    assert_eq!(token.len(), 43);
    let review = PreviewReviewRequest {
        session_id: session.clone(),
        selection: token.clone(),
        operation_id: "owner-click".into(),
    };
    assert!(!format!("{entries:?} {review:?}").contains(token));
    assert!(
        matches!(owner.preview_review(PreviewReviewRequest{session_id:second,..review.clone()}).await,
        Err(ClientError::Rpc(error)) if error.code==ErrorCode::Conflict)
    );
    let mut events = owner.events();
    owner.subscribe(Some(session)).await.unwrap();
    let (first, retry) = tokio::join!(
        owner.preview_review(review.clone()),
        owner.preview_review(review.clone())
    );
    let first = first.unwrap();
    assert_eq!(first, retry.unwrap());
    // The integration-test executable is an owner connection even when its hello
    // claims the display name of the installed window.
    let named_window = env.client_named("navak-app").await;
    use navak_ipc::{PreviewServerReply, PreviewServerRequest};
    let from_session = || review.session_id.clone();
    assert_eq!(
        named_window
            .preview_server(PreviewServerRequest::Status {
                session_id: from_session()
            })
            .await
            .unwrap(),
        PreviewServerReply::Stopped
    );
    for request in [
        PreviewServerRequest::Start {
            session_id: from_session(),
            selection: review.selection.clone(),
        },
        PreviewServerRequest::Stop {
            session_id: from_session(),
        },
    ] {
        assert!(matches!(named_window.preview_server(request).await,
            Err(ClientError::Rpc(e)) if e.code == ErrorCode::Other(navak_ipc::roles::FORBIDDEN_CODE.into())));
    }
    let tabs = named_window
        .preview_tabs(navak_ipc::PreviewTabsRequest {
            view_id: 1,
            action: navak_ipc::PreviewTabAction::Read,
        })
        .await;
    assert!(
        matches!(tabs, Err(ClientError::Rpc(error)) if error.code == ErrorCode::Other(navak_ipc::roles::FORBIDDEN_CODE.into()))
    );
    let attempted = named_window
        .outbox_decide(navak_ipc::DecideOutbox {
            id: first.id.clone(),
            expected_revision: Some(first.revision),
            decision: navak_ipc::OutboxDecision::Approve,
            operation_id: "spoofed-window".into(),
        })
        .await;
    assert!(
        matches!(attempted,Err(ClientError::Rpc(e)) if e.code==ErrorCode::Other(navak_ipc::roles::FORBIDDEN_CODE.into()))
    );

    let entry = owner.outbox_entry(first.id.clone()).await.unwrap().entry;
    assert_eq!(entry.state, OutboxState::Pending);
    assert_eq!(entry.revision, first.revision);
    assert_eq!(entry.class, navak_store::PREVIEW_LAUNCH_CLASS);
    assert!(!entry.text.contains("ENV_FIXTURE_CREDENTIAL"));
    assert!(!entry.text.contains("cli-fixture-credential"));
    assert!(!entry.text.contains(['\u{202e}', '\u{e0041}']));
    assert!(!entry.text.contains(token));
    let card: serde_json::Value = serde_json::from_str(&entry.text).unwrap();
    assert_eq!(card["command"], "fixture-never-execute");
    assert_eq!(
        card["args"],
        serde_json::json!([
            "",
            "two words",
            "--password",
            "***",
            "bidi\u{202e}content\u{e0041}"
        ])
    );
    assert_eq!(card["port"], 4242);
    assert_eq!(card["source"], ".navak/launch.toml");
    assert!(
        card["env"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == &serde_json::json!(["API_TOKEN", "***"]))
    );
    // A second, distinct action is a fence in the ordered event stream. A duplicate
    // publication of the first card would already have arrived before the fence.
    let other = owner
        .preview_review(PreviewReviewRequest {
            operation_id: "second-click".into(),
            ..review.clone()
        })
        .await
        .unwrap();
    let mut seen = Vec::new();
    next_event(&mut events, &mut seen, |event| match event {
        Event::OutboxAdded { entry } if entry.id == other.id => Some(()),
        _ => None,
    })
    .await;
    assert_eq!(
        seen.iter()
            .filter(|e| matches!(e,Event::OutboxAdded{entry} if entry.id == first.id))
            .count(),
        1
    );
    std::fs::write(&path, config.replace("4242", "4343")).unwrap();
    assert!(matches!(owner.preview_review(review.clone()).await,
        Err(ClientError::Rpc(e)) if e.code == ErrorCode::Conflict));
    std::fs::write(&path, config).unwrap();
    env.kill_engine(engine);
    env.start_engine().await;
    let owner = env.client().await;
    assert!(matches!(owner.preview_review(review.clone()).await,
        Err(ClientError::Rpc(e)) if e.code == ErrorCode::Conflict));
    let Reply::Found { entries, .. } = owner
        .preview_config(review.session_id.clone())
        .await
        .unwrap()
    else {
        panic!("missing restored configuration")
    };
    let Some(PreviewEntry::Server {
        selection: Some(fresh),
        ..
    }) = entries.into_iter().next()
    else {
        panic!("missing refreshed selection")
    };
    assert_ne!(&fresh, token);
    assert_eq!(
        owner
            .preview_review(PreviewReviewRequest {
                selection: fresh,
                ..review
            })
            .await
            .unwrap(),
        first
    );
}
