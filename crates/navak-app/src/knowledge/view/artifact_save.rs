//! Save only after the owner has picked a destination in the native dialog.

use std::io::{self, Write as _};
use std::path::Path;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use gpui_kit::{Context, PromptLevel, Window};
use navak_ipc::ArtifactDiagramFormat;

use super::super::artifacts::Export;
use super::KnowledgeView;

impl KnowledgeView {
    pub(super) fn choose_export_format(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(detail) = &self.artifacts.detail else {
            return;
        };
        if self.artifacts.busy() {
            return;
        }
        if detail.item.kind != "mermaid" {
            let request = self.artifacts.export_source();
            self.emit_all(request, cx);
            cx.notify();
            return;
        }
        let id = detail.item.id.clone();
        let version = detail.version;
        let strings = &self.strings.knowledge.artifacts;
        let choice = window.prompt(
            PromptLevel::Info,
            strings.diagram_format,
            None,
            &[strings.cancel, "Mermaid (.mmd)", "SVG", "PNG"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let format = match choice.await {
                Ok(1) => None,
                Ok(2) => Some(ArtifactDiagramFormat::Svg),
                Ok(3) => Some(ArtifactDiagramFormat::Png),
                _ => return,
            };
            let _ = this.update_in(cx, |view, _, cx| {
                if let Some(detail) = &view.artifacts.detail
                    && detail.item.id == id
                    && detail.version == version
                {
                    let request = view.artifacts.export_file(format);
                    view.emit_all(request, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn save_artifact(
        &mut self,
        export: Export,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        // An empty initial directory lets the Windows dialog remember the owner's last folder.
        let picked = cx.prompt_for_new_path(Path::new(""), Some(&export.suggested_name));
        let executor = cx.background_executor().clone();
        let strings = &self.strings.knowledge.artifacts;
        cx.spawn_in(window, async move |this, cx| {
            let saved = match picked.await {
                Ok(Ok(Some(path))) => {
                    let destination = path.clone();
                    match executor
                        .spawn(
                            async move { save_file(&destination, &export.encoded, export.format) },
                        )
                        .await
                    {
                        Ok(None) => true,
                        Ok(Some(temp)) => {
                            let answer = cx.update(|window, cx| {
                                window.prompt(
                                    PromptLevel::Warning,
                                    strings.replace_file,
                                    Some(&path.display().to_string()),
                                    &[strings.cancel_export, strings.replace],
                                    cx,
                                )
                            });
                            let Ok(answer) = answer else { return };
                            if !matches!(answer.await, Ok(1)) {
                                return;
                            }
                            executor
                                .spawn(async move { temp.persist(path).is_ok() })
                                .await
                        }
                        Err(_) => false,
                    }
                }
                Ok(Ok(None)) => return,
                _ => false,
            };
            let _ = this.update_in(cx, |view, _, cx| {
                if let Some(detail) = &view.artifacts.detail
                    && detail.item.id == export.id
                    && detail.version == export.version
                {
                    view.artifacts.export_saved = Some(saved);
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

/// A collision returns the complete temporary file. Only an explicit replacement consumes it.
fn save_file(
    path: &Path,
    encoded: &str,
    format: Option<ArtifactDiagramFormat>,
) -> io::Result<Option<tempfile::NamedTempFile>> {
    let max = format.map_or(2 * 1024 * 1024, ArtifactDiagramFormat::max_bytes);
    if encoded.len() > max.div_ceil(3) * 4 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let bytes = STANDARD.decode(encoded).map_err(io::Error::other)?;
    let valid = match format {
        Some(ArtifactDiagramFormat::Png) => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        Some(ArtifactDiagramFormat::Svg) => {
            std::str::from_utf8(&bytes).is_ok_and(|svg| svg.starts_with("<svg"))
        }
        None => std::str::from_utf8(&bytes).is_ok(),
    };
    if bytes.len() > max || !valid {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(&bytes)?;
    temp.as_file().sync_all()?;
    match temp.persist_noclobber(path) {
        Ok(_) => Ok(None),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => Ok(Some(error.file)),
        Err(error) => Err(error.error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exporting_keeps_the_whole_version_and_a_failed_export_preserves_the_previous_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("note.md");
        let source = "# Версия\r\n".repeat(10_000);
        assert!(
            save_file(&file, &STANDARD.encode(source.as_bytes()), None)
                .unwrap()
                .is_none()
        );
        assert_eq!(std::fs::read(&file).unwrap(), source.as_bytes());
        assert!(save_file(&file, "!", None).is_err());
        assert!(save_file(&file, &STANDARD.encode([0xff]), None).is_err());
        assert!(
            save_file(
                &file,
                &STANDARD.encode(b"<svg></svg>"),
                Some(ArtifactDiagramFormat::Png)
            )
            .is_err()
        );
        assert_eq!(std::fs::read(&file).unwrap(), source.as_bytes());
        let replacement = save_file(&file, &STANDARD.encode("edited"), None)
            .unwrap()
            .unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), source.as_bytes());
        replacement.persist(&file).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"edited");
    }
}
