//! `notes.*` through a real engine and the `navak` console, on a temporary notes folder.

#![expect(
    clippy::unwrap_used,
    reason = "test helpers fail the test by panicking"
)]

use crate::common;

use common::{TestEnv, stderr, stdout};
use navak_ipc::{CaptureNote, ErrorCode, ListNotes};

fn write_config(env: &TestEnv, notes: Option<&std::path::Path>) {
    let section = notes.map_or(String::new(), |n| {
        format!("[notes]\nfolder = '{}'\n", n.display())
    });
    std::fs::write(
        env.config_path(),
        format!(
            "schema_version = 10\n\
             [claude]\npath = '{fake}'\n\
             [history]\nrescan_minutes = 0\nprojects_dir = '{history}'\n\
             [notifications]\nenabled = false\n\
             [tray]\nenabled = false\n\
             [search]\nenabled = false\n{section}",
            fake = env.fake.display(),
            history = env.home().join("history").display(),
        ),
    )
    .unwrap();
}

fn code(e: &navak_ipc::ClientError) -> ErrorCode {
    match e {
        navak_ipc::ClientError::Rpc(err) => err.code.clone(),
        other => panic!("{other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn notes_are_listed_read_and_captured_from_a_session_and_shown_by_the_console() {
    let mut env = TestEnv::new("notes-on");
    let folder = env.home().join("notes");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("Groceries.md"),
        "# Groceries\n\nMilk and bread.\n",
    )
    .unwrap();
    write_config(&env, Some(&folder));
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();

    let captured = client
        .notes_capture(CaptureNote {
            text: "Use the staging pipe.".to_owned(),
            title: Some("Pipes".to_owned()),
            session_id: Some(session.id.clone()),
            ..CaptureNote::default()
        })
        .await
        .unwrap();
    let ghost = client
        .notes_capture(CaptureNote {
            text: "x".to_owned(),
            session_id: Some(navak_core::model::SessionId("no-such-session".to_owned())),
            ..CaptureNote::default()
        })
        .await
        .unwrap_err();
    let list = client.notes_list(ListNotes::default()).await.unwrap();
    let read = client.notes_read("Pipes.md".to_owned()).await.unwrap();
    let out = env.navak(&["notes", "search", "bread"]);

    assert!(captured.written);
    assert_eq!(captured.path, "Pipes.md");
    assert_eq!(code(&ghost), ErrorCode::NotFound);
    assert_eq!(list.total, 2);
    assert!(
        read.text
            .contains(&format!("navak:session/{}", session.id.0)),
        "{}",
        read.text
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("Groceries.md"), "{}", stdout(&out));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn notes_without_a_folder_are_refused_with_the_setting_to_set() {
    let mut env = TestEnv::new("notes-off");
    write_config(&env, None);
    env.start_engine().await;
    let client = env.client().await;

    let refused = client.notes_list(ListNotes::default()).await.unwrap_err();
    let out = env.navak(&["notes", "list"]);

    assert_eq!(code(&refused), ErrorCode::Unavailable);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("[notes] folder"), "{}", stderr(&out));
}
