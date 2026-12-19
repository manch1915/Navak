//! `notes.*` over temporary folders only.

use std::path::Path;

use super::*;

/// A notes folder inside a temporary folder, so "outside the notes folder" is still
/// inside the temporary one.
struct Notes {
    tmp: tempfile::TempDir,
}

impl Notes {
    fn root(&self) -> std::path::PathBuf {
        self.tmp.path().join("notes")
    }

    fn outside(&self) -> &Path {
        self.tmp.path()
    }
}

fn folder() -> Notes {
    let dir = Notes {
        tmp: tempfile::tempdir().unwrap(),
    };
    let root = dir.root();
    std::fs::create_dir_all(root.join("projects")).unwrap();
    std::fs::write(
        root.join("projects").join("Navak.md"),
        "---\ntitle: Navak\ntype: note\ntags: [rust, client]\n---\n# Navak\n\n\
         - [decision] Engine in Rust #arch\n- implements [[Engine]]\n",
    )
    .unwrap();
    std::fs::write(
        root.join("Groceries.md"),
        "# Groceries\n\nMilk and bread.\n",
    )
    .unwrap();
    std::fs::create_dir_all(root.join(".obsidian")).unwrap();
    std::fs::write(root.join(".obsidian").join("Hidden.md"), "# Hidden\n").unwrap();
    dir
}

fn ops(root: impl AsRef<Path>) -> NotesOps {
    NotesOps::new(
        Some(root.as_ref().to_path_buf()),
        crate::secrets::Masking::detached(),
    )
}

#[tokio::test]
async fn without_a_folder_every_method_should_be_refused_with_the_setting_to_set() {
    let ops = NotesOps::new(None, crate::secrets::Masking::detached());

    let list = ops.list(ListNotes::default()).await.unwrap_err();
    let capture = ops
        .capture(
            CaptureNote {
                text: "x".into(),
                ..CaptureNote::default()
            },
            None,
        )
        .await
        .unwrap_err();

    assert_eq!(list.code, ErrorCode::Unavailable);
    assert!(list.message.contains("[notes] folder"), "{}", list.message);
    assert_eq!(capture.code, ErrorCode::Unavailable);
}

#[tokio::test]
async fn the_list_should_page_filter_by_folder_and_skip_hidden_folders() {
    let dir = folder();
    let ops = ops(dir.root());

    let all = ops.list(ListNotes::default()).await.unwrap();
    let projects = ops
        .list(ListNotes {
            folder: Some("projects".into()),
            ..ListNotes::default()
        })
        .await
        .unwrap();
    let page = ops
        .list(ListNotes {
            limit: Some(1),
            offset: Some(1),
            ..ListNotes::default()
        })
        .await
        .unwrap();
    let climb = ops
        .list(ListNotes {
            folder: Some("../x".into()),
            ..ListNotes::default()
        })
        .await
        .unwrap_err();

    let mut paths: Vec<_> = all.notes.iter().map(|n| n.path.as_str()).collect();
    paths.sort_unstable();
    assert_eq!(paths, ["Groceries.md", "projects/Navak.md"]);
    assert_eq!(all.total, 2);
    assert_eq!(projects.notes.len(), 1);
    assert!(
        projects.notes[0]
            .tags
            .starts_with(&["rust".to_owned(), "client".to_owned()])
    );
    assert_eq!(page.notes.len(), 1);
    assert_eq!(page.total, 2);
    assert_eq!(climb.code, ErrorCode::BadRequest);
}

#[tokio::test]
async fn a_search_should_find_by_words_in_the_text() {
    let dir = folder();
    let ops = ops(dir.root());

    let hits = ops
        .search(SearchNotes {
            query: "bread".into(),
            limit: None,
        })
        .await
        .unwrap();
    let none = ops
        .search(SearchNotes {
            query: "  ".into(),
            limit: None,
        })
        .await
        .unwrap();

    assert_eq!(hits.hits.len(), 1);
    assert_eq!(hits.hits[0].path, "Groceries.md");
    assert!(hits.hits[0].snippet.contains("bread"));
    assert!(none.hits.is_empty());
}

#[tokio::test]
async fn a_read_should_return_the_note_and_refuse_paths_outside_the_folder() {
    let dir = folder();
    std::fs::write(dir.outside().join("outside.md"), "secret").ok();
    let ops = ops(dir.root());

    let note = ops
        .read(ReadNote {
            path: "projects/Navak.md".into(),
        })
        .await
        .unwrap();

    assert_eq!(note.title, "Navak");
    assert_eq!(note.fingerprint.len(), 64);
    assert!(note.text.starts_with("---\ntitle: Navak"));
    assert_eq!(note.observations[0].category, "decision");
    assert!(note.relations.iter().any(|r| r.target == "Engine"));
    for bad in [
        "../outside.md",
        r"C:\Windows\win.ini",
        "projects/../../outside.md",
        "CON.md",
        "notes.txt",
        ".obsidian/Hidden.md",
    ] {
        let err = ops.read(ReadNote { path: bad.into() }).await.unwrap_err();
        assert!(
            matches!(err.code, ErrorCode::BadRequest | ErrorCode::NotFound),
            "{bad}: {err:?}"
        );
        assert_ne!(
            err.code,
            ErrorCode::NotFound,
            "{bad} must be refused, not looked up"
        );
    }
}

#[tokio::test]
async fn a_capture_should_write_a_new_note_with_secrets_masked_and_never_overwrite() {
    let dir = folder();
    let ops = ops(dir.root());
    let capture = |preview| CaptureNote {
        text: "Deploy key sk-live-abcdefghijklmnopqrstuvwx1234 goes to the vault.".into(),
        title: Some("Groceries".into()),
        folder: None,
        tags: vec!["ops".into()],
        session_id: None,
        preview,
    };

    let shown = ops
        .capture(capture(true), Some("navak:session/s1".into()))
        .await
        .unwrap();
    let written = ops
        .capture(capture(false), Some("navak:session/s1".into()))
        .await
        .unwrap();

    assert!(!shown.written);
    assert_eq!(shown.path, "Groceries.md");
    assert!(written.written);
    assert_eq!(
        written.path, "Groceries 2.md",
        "the existing note is never overwritten"
    );
    assert_eq!(
        std::fs::read_to_string(dir.root().join("Groceries.md")).unwrap(),
        "# Groceries\n\nMilk and bread.\n"
    );
    let text = std::fs::read_to_string(dir.root().join("Groceries 2.md")).unwrap();
    assert!(
        !text.contains("sk-live-abcdefghijklmnopqrstuvwx1234"),
        "{text}"
    );
    assert!(!shown.text.contains("sk-live-abcdefghijklmnopqrstuvwx1234"));
    assert!(text.contains("navak:session/s1"), "{text}");
    assert!(text.contains("ops"), "{text}");
}

#[tokio::test]
async fn a_capture_should_mask_a_known_value_learned_after_start_plain_and_json_escaped() {
    // Fake and plain: no rule takes it for a key. Its JSON form escapes the slash.
    let value = "plain/owner-notes-value";
    let dir = folder();
    let masking = crate::secrets::Masking::detached();
    let ops = NotesOps::new(Some(dir.root()), masking.clone());
    let capture = |preview| CaptureNote {
        text: format!(r#"Login {value} and config {{"pass":"plain\/owner-notes-value"}} here."#),
        title: Some("Login".into()),
        folder: None,
        tags: Vec::new(),
        session_id: None,
        preview,
    };
    let before = ops.capture(capture(true), None).await.unwrap();
    assert!(before.text.contains(value), "{}", before.text);

    masking.learn(value);
    let shown = ops.capture(capture(true), None).await.unwrap();
    let written = ops.capture(capture(false), None).await.unwrap();

    let text = std::fs::read_to_string(dir.root().join(&written.path)).unwrap();
    for kept in [&shown.text, &text] {
        assert!(!kept.contains("owner-notes"), "{kept}");
        assert_eq!(kept.matches("known-secret").count(), 2, "{kept}");
        assert!(kept.contains("Login"), "{kept}");
    }
}

#[tokio::test]
async fn a_capture_should_refuse_a_folder_outside_empty_text_and_too_much_text() {
    let dir = folder();
    let ops = ops(dir.root());
    let with = |text: String, folder: Option<&str>| CaptureNote {
        text,
        title: Some("T".into()),
        folder: folder.map(str::to_owned),
        ..CaptureNote::default()
    };

    let outside = ops
        .capture(with("x".into(), Some("../escape")), None)
        .await
        .unwrap_err();
    let outside_preview = ops
        .capture(
            CaptureNote {
                preview: true,
                ..with("x".into(), Some("../escape"))
            },
            None,
        )
        .await
        .unwrap_err();
    let empty = ops
        .capture(with("  ".into(), None), None)
        .await
        .unwrap_err();
    let huge = ops
        .capture(
            with("a".repeat(navak_ipc::MAX_CAPTURE_BYTES + 1), None),
            None,
        )
        .await
        .unwrap_err();

    assert_eq!(outside.code, ErrorCode::BadRequest);
    assert_eq!(outside_preview.code, ErrorCode::BadRequest);
    assert_eq!(empty.code, ErrorCode::BadRequest);
    assert_eq!(huge.code, ErrorCode::TooLarge);
    assert!(!dir.outside().join("escape").exists());
}

#[tokio::test]
async fn m4_a_large_folder_should_stop_at_the_byte_limit() {
    let dir = folder();
    let root = dir.root();
    for i in 0..64 {
        std::fs::write(root.join(format!("n{i:02}.md")), "x".repeat(500 * 1024)).unwrap();
    }
    let ops = ops(&root);

    let list = ops.list(ListNotes::default()).await.unwrap();
    let hits = ops
        .search(SearchNotes {
            query: "xxx".into(),
            limit: Some(100),
        })
        .await
        .unwrap();

    // A list reads only the start of each note, so all of them fit its byte limit.
    assert!(!list.limited);
    assert_eq!(list.total, 66);
    assert!(
        hits.limited,
        "a search over 32 MiB must stop at the byte limit"
    );
    assert!(hits.hits.len() < 64);
}

#[tokio::test]
async fn m4_a_second_walk_should_wait_for_the_first() {
    let dir = folder();
    let ops = ops(dir.root());
    let held = std::sync::Arc::clone(&ops.walks)
        .acquire_owned()
        .await
        .unwrap();

    let waiting = tokio::spawn({
        let ops = ops.clone();
        async move { ops.list(ListNotes::default()).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let done_while_held = waiting.is_finished();
    drop(held);
    let list = waiting.await.unwrap().unwrap();

    assert!(!done_while_held, "a walk must not start while another runs");
    assert_eq!(list.total, 2);
}
