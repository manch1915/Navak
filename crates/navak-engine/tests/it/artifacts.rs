use navak_artifacts::{ArtifactKind, ArtifactStore, Limits};
use navak_ipc::{ArtifactLibraryReply as Reply, ArtifactLibraryRequest as Request};

use super::common::TestEnv;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the installed renderer, offline assets and desktop window"]
async fn the_installed_window_shows_a_formatted_document() -> Result<(), Box<dyn std::error::Error>>
{
    use std::path::PathBuf;
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt as _, BufReader};
    let mut env = TestEnv::new("installed-document-reader");
    env.start_engine().await;
    let client = env.client().await;
    let mut draft = env.new_session();
    draft.agent = navak_core::model::AgentKind::Codex;
    draft.title = Some("Документация".into());
    let session = client.create_session(draft).await?;
    let store = ArtifactStore::open(env.home().join("data/artifacts"), Limits::default())?;
    let note = store.create(
        "Заметки к выпуску",
        ArtifactKind::Markdown,
        concat!(
            "# Что изменилось в окне\n\n",
            "## Список проектов\n\nСессии из нескольких рабочих копий собраны под одним проектом. ",
            "Последняя активная сессия поднимает его в списке.\n\n",
            "## Перенос серверов MCP\n\n1. Откройте панель **MCP**.\n",
            "2. Посмотрите список серверов в предпросмотре.\n",
            "3. Подтвердите импорт. Движок применит настройки сразу.\n\n",
            "> Временные папки доступны через фильтр «Показать скрытые».\n"
        ),
        Some(session.id.as_str()),
    )?;
    drop(store);
    let library = client
        .artifact_library(Request::List {
            session_id: Some(session.id),
            trash: false,
            offset: 0,
        })
        .await?;
    assert!(
        matches!(library, Reply::Page { items, .. } if items.len() == 1 && items[0].id == note.id)
    );
    let engine_path =
        PathBuf::from(std::env::var_os("NAVAK_MEASURE_ENGINE").ok_or("missing installed engine")?);
    let app = engine_path.with_file_name("navak-app.exe");
    let theme = match std::env::var("NAVAK_DOCUMENT_TEST_THEME").as_deref() {
        Ok("light") => "--theme=light",
        _ => "--theme=dark",
    };
    let mut command = navak_win::spawn::command(app);
    command
        .env("NAVAK_HOME", env.home())
        .env("NAVAK_PIPE", &env.pipe)
        .env("NAVAK_TEST_OFFSCREEN", "1")
        .env("NAVAK_SHOT_ARTIFACTS", "document")
        .args(["--offscreen", "--no-focus", "--no-engine-start", theme])
        .stdout(Stdio::piped());
    let mut window = tokio::process::Command::from(command)
        .kill_on_drop(true)
        .spawn()?;
    let mut lines = BufReader::new(window.stdout.take().ok_or("missing window stdout")?).lines();
    tokio::time::timeout(std::time::Duration::from_secs(115), async {
        while let Some(line) = lines.next_line().await? {
            if line == "ARTIFACTS document ready" {
                return Ok(());
            }
            if line.starts_with("ARTIFACTS document failed") {
                return Err(std::io::Error::other(line));
            }
        }
        Err(std::io::Error::other(
            "document window closed before drawing",
        ))
    })
    .await??;
    if let Some(output) = std::env::var_os("NAVAK_DOCUMENT_TEST_SHOT") {
        let script =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/window-shot.ps1");
        let mut capture = navak_win::spawn::command("pwsh");
        let status = capture
            .args(["-NoProfile", "-File"])
            .arg(script)
            .arg("-ProcessId")
            .arg(window.id().ok_or("window exited")?.to_string())
            .arg("-Out")
            .arg(output)
            .status()?;
        assert!(status.success(), "could not capture the document window");
    }
    window.kill().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires the packaged renderer and artifact-lib next to the engine"]
async fn the_installed_engine_exports_the_four_window_formats() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use navak_ipc::ArtifactDiagramFormat;

    let mut env = TestEnv::new("installed-artifact-export");
    let root = env.home().join("data/artifacts");
    let store = ArtifactStore::open(&root, Limits::default()).unwrap();
    let html = concat!(
        "<style>body{margin:0}section{height:768px;background:#153d50}",
        "footer{height:64px;background:#ed965a}</style>",
        "<section>Релиз</section><footer>Конец страницы</footer>\r\n"
    );
    let md = "# Первый выпуск\r\n";
    let page = store
        .create("Page", ArtifactKind::Html, html, None)
        .unwrap();
    let note = store
        .create("Note", ArtifactKind::Markdown, md, None)
        .unwrap();
    let diagram = store
        .create(
            "Diagram",
            ArtifactKind::Mermaid,
            "flowchart LR\nA[First] --> B[Last]",
            None,
        )
        .unwrap();
    store
        .update(&diagram.id, "flowchart TB\nX[Revised] --> Y[Later]")
        .unwrap();
    drop(store);
    env.start_engine().await;
    let window = env.client_named("navak-export-test").await;
    for (key, text, has_more) in [(page.id, html, true), (note.id, md, false)] {
        let reply = window
            .artifact_library(Request::ExportSource {
                id: key.clone(),
                version: 1,
            })
            .await
            .unwrap();
        let Reply::ExportSource {
            id,
            version: 1,
            base64,
        } = reply
        else {
            panic!("expected a complete source version")
        };
        assert_eq!(id, key);
        assert_eq!(STANDARD.decode(base64).unwrap(), text.as_bytes());
        let mut first = None;
        for index in 0..=u16::from(has_more) {
            let rendered = window
                .artifact_library(Request::RenderPage {
                    id: key.clone(),
                    version: 1,
                    index,
                    theme: None,
                })
                .await
                .unwrap();
            let Reply::RenderedPage {
                id,
                version,
                index: returned,
                more,
                base64,
            } = rendered
            else {
                panic!("expected a visual document page")
            };
            assert_eq!(
                (id.as_str(), version, returned, more),
                (key.as_str(), 1, index, has_more && index == 0)
            );
            let png = STANDARD.decode(base64).unwrap();
            assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
            if let Some(previous) = first.replace(png) {
                assert!(
                    Some(&previous) != first.as_ref(),
                    "the second viewport repeated the first"
                );
            }
        }
    }
    for expected in [ArtifactDiagramFormat::Svg, ArtifactDiagramFormat::Png] {
        let reply = window
            .artifact_library(Request::ExportDiagram {
                id: diagram.id.clone(),
                version: 1,
                format: expected,
            })
            .await
            .unwrap();
        let Reply::ExportDiagram {
            id,
            version: 1,
            format,
            base64,
        } = reply
        else {
            panic!("expected an image of version one")
        };
        assert_eq!(id, diagram.id);
        assert_eq!(format, expected);
        let bytes = STANDARD.decode(base64).unwrap();
        match format {
            ArtifactDiagramFormat::Svg => {
                let svg = std::str::from_utf8(&bytes).unwrap();
                assert!(svg.starts_with("<svg") && svg.contains("First") && svg.contains("Last"));
                assert!(!svg.contains("Revised"));
                let again = window
                    .artifact_library(Request::ExportDiagram {
                        id: diagram.id.clone(),
                        version: 1,
                        format,
                    })
                    .await
                    .unwrap();
                let Reply::ExportDiagram { base64, .. } = again else {
                    panic!("expected SVG")
                };
                assert!(
                    bytes == STANDARD.decode(base64).unwrap(),
                    "same version produced different SVG bytes"
                );
            }
            ArtifactDiagramFormat::Png => {
                assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
                let width = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
                let height = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
                assert!(width > height && height > 0);
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_window_can_compare_disk_versions_and_restore_an_artifact_after_restart() {
    let mut env = TestEnv::new("artifact-library");
    let root = env.home().join("data").join("artifacts");
    let store = ArtifactStore::open(root, Limits::default()).unwrap();
    let meta = store
        .create(
            "Release notes",
            ArtifactKind::Markdown,
            "First draft\n",
            None,
        )
        .unwrap();
    store.update(&meta.id, "Final draft\n").unwrap();
    let long_source = "# Сводка\r\n".repeat(10_000);
    let long_note = store
        .create("Long note", ArtifactKind::Markdown, &long_source, None)
        .unwrap();
    drop(store);

    let engine = env.start_engine().await;
    let window = env.client_named("navak-app").await;
    let exported = window
        .artifact_library(Request::ExportSource {
            id: long_note.id.clone(),
            version: 1,
        })
        .await
        .unwrap();
    let Reply::ExportSource {
        id,
        version: 1,
        base64,
    } = exported
    else {
        panic!("expected the entire version")
    };
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    assert_eq!(id, long_note.id);
    assert_eq!(STANDARD.decode(base64).unwrap(), long_source.as_bytes());
    let diff = window
        .artifact_library(Request::Compare {
            id: meta.id.clone(),
            from: 1,
            to: 2,
        })
        .await
        .unwrap();
    assert!(
        matches!(diff, Reply::Text { text, version: 2, truncated: false, .. }
        if text.contains("-First draft") && text.contains("+Final draft"))
    );
    assert_eq!(
        window
            .artifact_library(Request::Trash {
                id: meta.id.clone()
            })
            .await
            .unwrap(),
        Reply::Changed
    );
    drop(window);
    env.kill_engine(engine);
    env.start_engine().await;

    let window = env.client_named("navak-app").await;
    let list = |trash| Request::List {
        session_id: None,
        trash,
        offset: 0,
    };
    let bin = window.artifact_library(list(true)).await.unwrap();
    assert!(matches!(bin, Reply::Page { items, next: None }
        if items.len() == 1 && items[0].id == meta.id && items[0].latest == 2));
    assert_eq!(
        window
            .artifact_library(Request::Restore {
                id: meta.id.clone()
            })
            .await
            .unwrap(),
        Reply::Changed
    );
    let live = window.artifact_library(list(false)).await.unwrap();
    assert!(matches!(live, Reply::Page { items, .. }
        if items.len() == 2 && items.iter().any(|row| row.title == "Release notes")));
}
