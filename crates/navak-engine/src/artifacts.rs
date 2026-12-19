//! The owner's versioned artifact library. SQLite, file reads, masking and diffs run off the runtime.

mod agent;
#[cfg(test)]
pub(crate) use agent::tests::connect_named as connect_named_session_tools;
#[cfg(test)]
pub(crate) use agent::tests::{call as call_session_tool, connect as connect_session_tools};
mod diagram;
pub(crate) mod publication;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use navak_artifacts::{ArtifactError, ArtifactStore, Limits, unified_diff};
use navak_ipc::{
    ARTIFACTS_PER_PAGE, ArtifactLibraryReply, ArtifactLibraryRequest, ArtifactRow, ErrorCode,
    RpcError,
};
use navak_redact::Redactor;
use tokio::sync::{Mutex, Semaphore};

use crate::secrets::Masking;

const PREVIEW_BYTES: usize = 64 * 1024;
// Both bounds apply to each complete input. The worst-case line diff is quadratic in line count.
const DIFF_BYTES: usize = 128 * 1024;
const DIFF_LINES: usize = 1024;

#[derive(Clone)]
pub(crate) struct Artifacts {
    root: PathBuf,
    masking: Masking,
    store: Arc<Mutex<Option<ArtifactStore>>>,
    renderer: Arc<Semaphore>,
}

impl std::fmt::Debug for Artifacts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Artifacts").finish_non_exhaustive()
    }
}

impl Artifacts {
    pub(crate) fn new(data_dir: PathBuf, masking: Masking) -> Self {
        Self {
            root: data_dir.join("artifacts"),
            masking,
            store: Arc::default(),
            renderer: Arc::new(Semaphore::new(1)),
        }
    }

    pub(crate) async fn apply(
        &self,
        request: ArtifactLibraryRequest,
    ) -> Result<ArtifactLibraryReply, RpcError> {
        let _permit = if matches!(
            request,
            ArtifactLibraryRequest::ExportDiagram { .. }
                | ArtifactLibraryRequest::RenderPage { .. }
        ) {
            Some(self.renderer.try_acquire().map_err(|_| {
                RpcError::new(ErrorCode::Unavailable, "another artifact is rendering")
            })?)
        } else {
            None
        };
        let prepared = self
            .with_store(move |store, masking| execute(store, masking, request))
            .await?;
        match prepared {
            Prepared::Reply(reply) => Ok(reply),
            Prepared::Render {
                id,
                version,
                target,
                page,
                html_sha256,
                mask_generation,
            } => {
                let image = diagram::render(&self.root, &page, &html_sha256, target).await?;
                target.reply(id, version, image, mask_generation, &self.masking)
            }
        }
    }

    async fn with_store<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&ArtifactStore, &Masking) -> Result<T, RpcError> + Send + 'static,
    ) -> Result<T, RpcError> {
        // Wait asynchronously. Moving the guard into the job also serializes calls when an IPC
        // client disconnects while its blocking operation is still running.
        let mut guard = Arc::clone(&self.store).lock_owned().await;
        let root = self.root.clone();
        let masking = self.masking.clone();
        tokio::task::spawn_blocking(move || {
            let store = match &mut *guard {
                Some(store) => store,
                empty @ None => {
                    let store =
                        ArtifactStore::open(&root, Limits::default()).map_err(store_error)?;
                    diagram::recover_profiles(&root)
                        .map_err(|_| RpcError::internal("diagram profile recovery failed"))?;
                    let now = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs();
                    store.cleanup(now).map_err(store_error)?;
                    empty.insert(store)
                }
            };
            operation(store, &masking)
        })
        .await
        .map_err(|_| RpcError::internal("artifact library worker failed"))?
    }
}

enum Prepared {
    Reply(ArtifactLibraryReply),
    Render {
        id: String,
        version: u32,
        target: diagram::Target,
        page: String,
        html_sha256: String,
        mask_generation: u64,
    },
}

fn required_redactor(masking: &Masking) -> Result<Arc<Redactor>, RpcError> {
    masking
        .redactor()
        .ok_or_else(|| RpcError::new(ErrorCode::Unavailable, "artifact masking is unavailable"))
}

fn check_render_generation(masking: &Masking, generation: u64) -> Result<(), RpcError> {
    if masking.known().generation() != generation {
        return Err(RpcError::conflict(
            "artifact masking changed during rendering",
        ));
    }
    Ok(())
}

fn prepare_render(
    store: &ArtifactStore,
    id: String,
    version: u32,
    target: diagram::Target,
    masking: &Masking,
) -> Result<Prepared, RpcError> {
    // The effective revision is published while the update still holds the matcher
    // write lock. Equal revisions around get() identify one consistent snapshot.
    let mask_generation = masking.known().generation();
    let redactor = required_redactor(masking)?;
    check_render_generation(masking, mask_generation)?;
    let mask = |text: &str| redactor.redact(text).text;
    let page = match target {
        diagram::Target::Diagram(_) => store.prepare_diagram(&id, version, mask),
        diagram::Target::Document { .. } => store.prepare_document(&id, version, mask),
    }
    .map_err(store_error)?;
    let (label, _) = page
        .host
        .split_once('.')
        .ok_or_else(|| RpcError::internal("invalid artifact host"))?;
    Ok(Prepared::Render {
        id,
        version,
        target,
        page: label.to_owned(),
        html_sha256: page.html_sha256,
        mask_generation,
    })
}

fn execute(
    store: &ArtifactStore,
    masking: &Masking,
    request: ArtifactLibraryRequest,
) -> Result<Prepared, RpcError> {
    let reply = match request {
        ArtifactLibraryRequest::List {
            session_id,
            trash,
            offset,
        } => {
            let redactor = required_redactor(masking)?;
            let (rows, next) = store
                .page(
                    session_id.as_ref().map(|s| s.as_str()),
                    trash,
                    offset,
                    ARTIFACTS_PER_PAGE,
                )
                .map_err(store_error)?;
            let items = rows
                .into_iter()
                .map(|row| ArtifactRow {
                    id: row.id,
                    title: redactor.redact(&row.title).text,
                    kind: row.kind.as_str().into(),
                    latest: row.latest,
                })
                .collect();
            Ok(ArtifactLibraryReply::Page { items, next })
        }
        ArtifactLibraryRequest::Read { id, version } => {
            let redactor = required_redactor(masking)?;
            let (version, source) = store.read(&id, version).map_err(store_error)?;
            Ok(preview(id, version.n, redactor.redact(&source).text))
        }
        ArtifactLibraryRequest::ExportSource { id, version } => {
            let redactor = required_redactor(masking)?;
            let (_, raw) = store.read(&id, Some(version)).map_err(store_error)?;
            let source = redactor.redact(&raw).text;
            if source.len() > store.limits().max_version_bytes {
                return Err(RpcError::new(
                    ErrorCode::TooLarge,
                    "masked artifact exceeds the export limit",
                ));
            }
            Ok(ArtifactLibraryReply::ExportSource {
                id,
                version,
                base64: STANDARD.encode(source.as_bytes()),
            })
        }
        ArtifactLibraryRequest::ExportDiagram {
            id,
            version,
            format,
        } => {
            return prepare_render(
                store,
                id,
                version,
                diagram::Target::Diagram(format),
                masking,
            );
        }
        ArtifactLibraryRequest::RenderPage {
            id,
            version,
            index,
            theme,
        } => {
            return prepare_render(
                store,
                id,
                version,
                diagram::Target::Document { index, theme },
                masking,
            );
        }
        ArtifactLibraryRequest::Compare { id, from, to } => {
            let redactor = required_redactor(masking)?;
            let read = |n| {
                let (_, raw) = store.read(&id, Some(n)).map_err(store_error)?;
                diff_input(&redactor, &raw)
            };
            let old = read(from)?;
            let new = read(to)?;
            let text = unified_diff(&old, &new, &format!("v{from}"), &format!("v{to}"));
            Ok(preview(id, to, text))
        }
        ArtifactLibraryRequest::Trash { id } => {
            store.delete(&id).map_err(store_error)?;
            Ok(ArtifactLibraryReply::Changed)
        }
        ArtifactLibraryRequest::Restore { id } => {
            store.restore(&id).map_err(store_error)?;
            Ok(ArtifactLibraryReply::Changed)
        }
    };
    reply.map(Prepared::Reply)
}

fn diff_input(redactor: &Redactor, raw: &str) -> Result<String, RpcError> {
    let too_large = || {
        RpcError::new(
            ErrorCode::TooLarge,
            "comparison supports up to 128 KiB and 1024 lines per version",
        )
    };
    if raw.len() > DIFF_BYTES {
        return Err(too_large());
    }
    // similar accepts lone CR and LF as well as CRLF when tokenizing lines.
    let endings = raw
        .match_indices(['\r', '\n'])
        .filter(|(i, c)| *c == "\r" || !raw[..*i].ends_with('\r'))
        .take(DIFF_LINES + 1)
        .count();
    let tail = usize::from(!raw.is_empty() && !raw.ends_with(['\r', '\n']));
    if endings + tail > DIFF_LINES {
        return Err(too_large());
    }
    let masked = redactor.redact(raw).text;
    if masked.len() > DIFF_BYTES {
        return Err(too_large());
    }
    Ok(masked)
}

fn preview(id: String, version: u32, mut text: String) -> ArtifactLibraryReply {
    let truncated = text.len() > PREVIEW_BYTES;
    if truncated {
        text.truncate(navak_ipc::floor_char_boundary(&text, PREVIEW_BYTES));
    }
    ArtifactLibraryReply::Text {
        id,
        version,
        text,
        truncated,
    }
}

// Filenames, OS errors and malformed index values can all contain private text.
fn store_error(error: ArtifactError) -> RpcError {
    match error {
        ArtifactError::NotFound(_) | ArtifactError::VersionNotFound { .. } => {
            RpcError::not_found("artifact or version not found")
        }
        ArtifactError::InvalidId => RpcError::bad_request("invalid artifact identifier"),
        ArtifactError::NotDiagram => RpcError::bad_request("a Mermaid diagram is required"),
        ArtifactError::NotDocument => {
            RpcError::bad_request("an HTML or Markdown document is required")
        }
        ArtifactError::TooLarge { .. } => {
            RpcError::new(ErrorCode::TooLarge, "artifact exceeds the size limit")
        }
        _ => RpcError::internal("artifact library could not complete the operation"),
    }
}

#[cfg(test)]
mod tests {
    use navak_artifacts::ArtifactKind;
    use navak_core::model::SessionId;

    use super::*;

    async fn page(
        ops: &Artifacts,
        session: Option<&str>,
        trash: bool,
        offset: u32,
    ) -> (Vec<ArtifactRow>, Option<u32>) {
        let request = ArtifactLibraryRequest::List {
            session_id: session.map(|s| SessionId(s.into())),
            trash,
            offset,
        };
        let ArtifactLibraryReply::Page { items, next } = ops.apply(request).await.unwrap() else {
            panic!("expected a page")
        };
        (items, next)
    }

    async fn text(ops: &Artifacts, request: ArtifactLibraryRequest) -> (String, u32, String, bool) {
        let ArtifactLibraryReply::Text {
            id,
            version,
            text,
            truncated,
        } = ops.apply(request).await.unwrap()
        else {
            panic!("expected text")
        };
        (id, version, text, truncated)
    }

    #[tokio::test]
    async fn library_reopens_disk_versions_masks_text_and_round_trips_the_recycle_bin() {
        let data = tempfile::tempdir().unwrap();
        let masking = Masking::detached();
        let ops = Artifacts::new(data.path().into(), masking.clone());
        assert!(!data.path().join("artifacts").exists());
        let title_secret = "private-fixture-title";
        let multiline = "fixture-first-half\nfixture-second-half";
        let store = ArtifactStore::open(data.path().join("artifacts"), Limits::default()).unwrap();
        let meta = store
            .create(
                &format!("Заметка {title_secret}"),
                ArtifactKind::Markdown,
                &format!("before\n{multiline}\n"),
                Some("one"),
            )
            .unwrap();
        store.update(&meta.id, "after 🪁\n").unwrap();
        drop(store);
        masking.learn(title_secret);
        masking.learn(multiline);
        let (items, next) = page(&ops, Some("one"), false, 0).await;
        assert_eq!((items.len(), next), (1, None));
        assert_eq!(
            (&items[0].id, items[0].latest, items[0].kind.as_str()),
            (&meta.id, 2, "markdown")
        );
        assert!(items[0].title.starts_with("Заметка "));
        assert!(!items[0].title.contains(title_secret));
        let read = |version| ArtifactLibraryRequest::Read {
            id: meta.id.clone(),
            version,
        };
        let (_, version, body, truncated) = text(&ops, read(Some(1))).await;
        assert_eq!(version, 1);
        assert!(!truncated && body.starts_with("before\n") && !body.contains("fixture-first-half"));
        let (id, version, body, truncated) = text(&ops, read(None)).await;
        assert_eq!(
            (id, version, body, truncated),
            (meta.id.clone(), 2, "after 🪁\n".to_owned(), false)
        );
        let (_, _, diff, truncated) = text(
            &ops,
            ArtifactLibraryRequest::Compare {
                id: meta.id.clone(),
                from: 1,
                to: 2,
            },
        )
        .await;
        assert!(diff.contains("-before") && diff.contains("+after 🪁") && !truncated);
        assert!(!diff.contains("fixture-first-half") && !diff.contains("fixture-second-half"));
        assert_eq!(
            ops.apply(ArtifactLibraryRequest::Trash {
                id: meta.id.clone()
            })
            .await
            .unwrap(),
            ArtifactLibraryReply::Changed
        );
        assert!(page(&ops, None, false, 0).await.0.is_empty());
        assert_eq!(page(&ops, Some("one"), true, 0).await.0[0].id, meta.id);
        assert!(page(&ops, Some("other"), true, 0).await.0.is_empty());
        assert_eq!(
            ops.apply(read(None)).await.unwrap_err().code,
            ErrorCode::NotFound
        );
        assert_eq!(
            ops.apply(ArtifactLibraryRequest::Restore {
                id: meta.id.clone()
            })
            .await
            .unwrap(),
            ArtifactLibraryReply::Changed
        );
        drop(ops);
        let reopened = Artifacts::new(data.path().into(), masking);
        assert_eq!(text(&reopened, read(None)).await.2, "after 🪁\n");
    }

    #[tokio::test]
    async fn library_pages_have_no_overlap_and_do_not_include_other_sessions() {
        let data = tempfile::tempdir().unwrap();
        let store = ArtifactStore::open(data.path().join("artifacts"), Limits::default()).unwrap();
        store
            .create("other", ArtifactKind::Html, "", Some("two"))
            .unwrap();
        for i in 0..33 {
            store
                .create(&format!("title {i}"), ArtifactKind::Html, "", Some("one"))
                .unwrap();
        }
        let expected: Vec<_> = store
            .list(Some("one"))
            .unwrap()
            .into_iter()
            .map(|m| m.id)
            .collect();
        drop(store);
        let ops = Artifacts::new(data.path().into(), Masking::detached());
        let (first, next) = page(&ops, Some("one"), false, 0).await;
        assert_eq!((first.len(), next), (32, Some(32)));
        let (last, next) = page(&ops, Some("one"), false, next.unwrap()).await;
        assert_eq!((last.len(), next), (1, None));
        let found: Vec<_> = first.into_iter().chain(last).map(|m| m.id).collect();
        assert_eq!(found, expected);
        assert!(page(&ops, None, false, u32::MAX).await.0.is_empty());
    }

    #[tokio::test]
    async fn previews_mask_before_cutting_and_reject_oversized_comparisons() {
        let data = tempfile::tempdir().unwrap();
        let store = ArtifactStore::open(data.path().join("artifacts"), Limits::default()).unwrap();
        let masking = Masking::detached();
        let secret = "private-boundary-fixture";
        masking.learn(secret);
        let raw = format!(
            "{}{secret}{}",
            " ".repeat(PREVIEW_BYTES - 8),
            "界".repeat(100)
        );
        let meta = store
            .create("preview", ArtifactKind::Html, &raw, None)
            .unwrap();
        store
            .update(&meta.id, &format!("ab{}", "界".repeat(PREVIEW_BYTES)))
            .unwrap();
        store
            .update(&meta.id, &"x\n".repeat(DIFF_LINES + 1))
            .unwrap();
        store
            .update(&meta.id, &"x\r".repeat(DIFF_LINES + 1))
            .unwrap();
        drop(store);
        let ops = Artifacts::new(data.path().into(), masking);
        let read = |n| ArtifactLibraryRequest::Read {
            id: meta.id.clone(),
            version: Some(n),
        };
        let (_, _, preview, truncated) = text(&ops, read(1)).await;
        assert!(truncated && preview.len() <= PREVIEW_BYTES && !preview.contains("private-"));
        let (_, _, unicode, truncated) = text(&ops, read(2)).await;
        assert!(truncated && unicode.len() == PREVIEW_BYTES - 2 && unicode.ends_with('界'));
        for to in [2, 3, 4] {
            let request = ArtifactLibraryRequest::Compare {
                id: meta.id.clone(),
                from: 1,
                to,
            };
            assert_eq!(
                ops.apply(request).await.unwrap_err().code,
                ErrorCode::TooLarge
            );
        }
    }

    #[tokio::test]
    async fn indexing_error_keeps_a_private_legacy_filename_inside_the_engine() {
        let data = tempfile::tempdir().unwrap();
        let items = data.path().join("artifacts/items");
        std::fs::create_dir_all(&items).unwrap();
        let secret = "private-filename-fixture";
        std::fs::write(items.join(format!("{secret}.json")), "{").unwrap();
        let ops = Artifacts::new(data.path().into(), Masking::detached());
        let error = ops
            .apply(ArtifactLibraryRequest::List {
                session_id: None,
                trash: false,
                offset: 0,
            })
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Internal);
        assert!(!error.message.contains(secret));
    }
}
