//! `instructions.*` through a real engine: a session's `CLAUDE.md` and the global
//! `AGENTS.md`, with the agents' folders in a temporary one.

use crate::common;

use common::TestEnv;
use navak_ipc::{
    ErrorCode, InstructionsFile, InstructionsPlace, ReadInstructions, WriteInstructions,
};

fn code(e: &navak_ipc::ClientError) -> ErrorCode {
    match e {
        navak_ipc::ClientError::Rpc(err) => err.code.clone(),
        other => panic!("{other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn instruction_files_are_read_and_replaced_with_a_backup_and_a_stale_write_is_refused() {
    let mut env = TestEnv::new("instructions");
    let home = env.home().to_path_buf();
    std::fs::write(
        env.config_path(),
        format!(
            "schema_version = 9\n\
             [claude]\npath = '{fake}'\n\
             [history]\nrescan_minutes = 0\nprojects_dir = '{history}'\n\
             [notifications]\nenabled = false\n\
             [tray]\nenabled = false\n\
             [search]\nenabled = false\n\
             [skills]\nclaude_dir = '{claude}'\ncodex_dir = '{codex}'\n",
            fake = env.fake.display(),
            history = home.join("history").display(),
            claude = home.join("claude").display(),
            codex = home.join("codex").display(),
        ),
    )
    .unwrap();
    std::fs::write(env.work.join("CLAUDE.md"), "# Old\n").unwrap();
    env.start_engine().await;
    let client = env.client().await;
    let session = client.create_session(env.new_session()).await.unwrap();
    let project = InstructionsPlace::Project {
        session_id: session.id.clone(),
    };

    let read = client
        .instructions_read(ReadInstructions {
            file: InstructionsFile::ClaudeMd,
            place: project.clone(),
        })
        .await
        .unwrap();
    assert!(read.exists);
    assert_eq!(read.text, "# Old\n");

    let write = |text: &str, base: &str| WriteInstructions {
        file: InstructionsFile::ClaudeMd,
        place: project.clone(),
        text: text.to_owned(),
        base: base.to_owned(),
    };
    let done = client
        .instructions_write(write("# New\n", &read.fingerprint))
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(env.work.join("CLAUDE.md")).unwrap(),
        "# New\n"
    );
    assert_eq!(
        std::fs::read_to_string(done.backup.unwrap()).unwrap(),
        "# Old\n"
    );
    // The old fingerprint no longer matches: nothing is written.
    let stale = client
        .instructions_write(write("# Lost\n", &read.fingerprint))
        .await
        .unwrap_err();
    assert_eq!(code(&stale), ErrorCode::Changed);
    assert_eq!(
        std::fs::read_to_string(env.work.join("CLAUDE.md")).unwrap(),
        "# New\n"
    );

    // The global AGENTS.md lives in Codex's folder, made on the first write.
    let global = client
        .instructions_write(WriteInstructions {
            file: InstructionsFile::AgentsMd,
            place: InstructionsPlace::Global,
            text: "# Everywhere\n".to_owned(),
            base: String::new(),
        })
        .await
        .unwrap();
    assert!(global.backup.is_none());
    assert_eq!(
        std::fs::read_to_string(home.join("codex").join("AGENTS.md")).unwrap(),
        "# Everywhere\n"
    );

    // A session that does not exist names no folder.
    let missing = client
        .instructions_read(ReadInstructions {
            file: InstructionsFile::ClaudeMd,
            place: InstructionsPlace::Project {
                session_id: navak_core::model::SessionId("nope".to_owned()),
            },
        })
        .await
        .unwrap_err();
    assert_eq!(code(&missing), ErrorCode::NotFound);
}
