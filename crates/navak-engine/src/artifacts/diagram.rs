//! One hidden renderer per export, in an engine-owned temporary directory.

#[path = "diagram_profiles.rs"]
mod profiles;

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use navak_core::paths::{HOME_OVERRIDE_ENV, Paths};
use navak_ipc::{
    ArtifactDiagramFormat as Format, ArtifactLibraryReply, ArtifactPageTheme, ErrorCode, RpcError,
};
use navak_win::pipe_peer::{PeerProcess, new_agent_job};
use navak_win::{CREATE_SUSPENDED, resume_process};
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::process::Command;

const REPLY_LIMIT: usize = 6 * 1024 * 1024;

#[derive(Clone, Copy)]
pub(super) enum Target {
    Diagram(Format),
    Document {
        index: u16,
        theme: Option<ArtifactPageTheme>,
    },
}

pub(super) struct Rendered {
    base64: String,
    more: bool,
}

impl Target {
    fn request(self, page: &str, sha256: &str) -> serde_json::Value {
        match self {
            Self::Diagram(format) => serde_json::json!({"op":format,"page":page,"sha256":sha256}),
            Self::Document { index, theme } => {
                let mut request =
                    serde_json::json!({"op":"page_png","page":page,"sha256":sha256,"index":index});
                if let Some(theme) = theme {
                    request["theme"] = serde_json::json!(theme);
                }
                request
            }
        }
    }

    pub(super) fn reply(
        self,
        id: String,
        version: u32,
        rendered: Rendered,
        mask_generation: u64,
        masking: &crate::secrets::Masking,
    ) -> Result<ArtifactLibraryReply, RpcError> {
        super::check_render_generation(masking, mask_generation)?;
        let Rendered { base64, more } = rendered;
        Ok(match self {
            Self::Diagram(format) => ArtifactLibraryReply::ExportDiagram {
                id,
                version,
                format,
                base64,
            },
            Self::Document { index, .. } => ArtifactLibraryReply::RenderedPage {
                id,
                version,
                index,
                more,
                base64,
            },
        })
    }
}

fn unavailable() -> RpcError {
    RpcError::new(ErrorCode::Unavailable, "artifact renderer is unavailable")
}

pub(super) fn recover_profiles(root: &Path) -> std::io::Result<()> {
    profiles::recover(root)
}

pub(super) async fn render(
    root: &Path,
    page: &str,
    sha256: &str,
    target: Target,
) -> Result<Rendered, RpcError> {
    let paths = Paths::from_env().map_err(|_| unavailable())?;
    if paths.data_dir().join("artifacts") != root
        || page.len() != 32
        || !page
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(unavailable());
    }
    let root = root.to_owned();
    let job = new_agent_job(None).map_err(|_| unavailable())?;
    let cleanup_job = job.clone();
    let (ready, location) = tokio::sync::oneshot::channel();
    let (release, released) = tokio::sync::oneshot::channel::<()>();
    // The blocking worker owns the directory pins and lease. Dropping the RPC future
    // also drops the release sender, including on client cancellation. The worker
    // retains the job long enough to confirm every WebView2 descendant has left.
    let cleanup = tokio::task::spawn_blocking(move || {
        let profile = profiles::Profile::new(&root)?;
        let _ = ready.send(profile.path().to_owned());
        let _ = released.blocking_recv();
        stop_job(&cleanup_job)?;
        profile.clean()
    });
    let temp = location.await.map_err(|_| unavailable())?;
    let result = run(&paths, &temp, &job, page, sha256, target).await;
    drop(job);
    drop(release);
    cleanup
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| unavailable())?;
    result
}

fn stop_job(job: &navak_win::Job) -> std::io::Result<()> {
    let active = || {
        job.accounting()
            .map(|a| a.active_processes)
            .map_err(std::io::Error::other)
    };
    if active()? == 0 {
        return Ok(());
    }
    job.terminate(1).map_err(std::io::Error::other)?;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while active()? != 0 {
        if std::time::Instant::now() >= deadline {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "renderer job still active",
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

async fn run(
    paths: &Paths,
    temp: &Path,
    job: &navak_win::Job,
    page: &str,
    sha256: &str,
    target: Target,
) -> Result<Rendered, RpcError> {
    let executable = std::env::current_exe().map_err(|_| unavailable())?;
    let install = executable.parent().ok_or_else(unavailable)?;
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let mut command = Command::from(navak_win::spawn::command(
        install.join("navak-artifact-render.exe"),
    ));
    if std::env::var_os(HOME_OVERRIDE_ENV).is_some_and(|home| !home.is_empty()) {
        command.env(
            HOME_OVERRIDE_ENV,
            paths.data_dir().parent().ok_or_else(unavailable)?,
        );
    }
    let mut child = command
        .current_dir(install)
        .env("TEMP", temp)
        .env("TMP", temp)
        .env("NAVAK_ARTIFACT_ENGINE_CLEANUP", &nonce)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(navak_win::spawn::no_window_flags(CREATE_SUSPENDED))
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| unavailable())?;
    let pid = child.id().ok_or_else(unavailable)?;
    job.assign_pid(pid).map_err(|_| unavailable())?;
    resume_process(pid).map_err(|_| unavailable())?;
    let mut stdin = child.stdin.take().ok_or_else(unavailable)?;
    let mut stdout = BufReader::new(child.stdout.take().ok_or_else(unavailable)?);
    let request = target.request(page, sha256).to_string();
    let exchange = async {
        stdin
            .write_all(request.as_bytes())
            .await
            .map_err(|_| unavailable())?;
        drop(stdin);
        // Older bundled helpers start with their JSON reply. A managed helper
        // announces the browser while it still owns the live WebView. Only
        // this job can finish the shutdown of a process verified here.
        let peer = if stdout.fill_buf().await.map_err(|_| unavailable())?.first() == Some(&b'S') {
            let mut header = Vec::new();
            (&mut stdout)
                .take(48)
                .read_until(b'\n', &mut header)
                .await
                .map_err(|_| unavailable())?;
            let browser = browser_id(&header)
                .filter(|id| *id != pid)
                .ok_or_else(unavailable)?;
            let peer = confirm_browser(job, temp, &nonce, browser).await?;
            Some((browser, peer))
        } else {
            None
        };
        let mut response = Vec::new();
        stdout
            .take((REPLY_LIMIT + 1) as u64)
            .read_to_end(&mut response)
            .await
            .map_err(|_| unavailable())?;
        if response.len() > REPLY_LIMIT {
            return Err(unavailable());
        }
        let status = child.wait().await.map_err(|_| unavailable())?;
        let pending = if status.code() == Some(3) {
            Some(peer.as_ref().ok_or_else(unavailable)?.0)
        } else if !status.success() {
            if status.code() == Some(2) && matches!(target, Target::Document { .. }) {
                return Err(RpcError::new(
                    ErrorCode::Changed,
                    "document page no longer exists",
                ));
            }
            return Err(unavailable());
        } else {
            None
        };
        image(&response, target, pending).ok_or_else(unavailable)
    };
    tokio::time::timeout(Duration::from_secs(55), exchange)
        .await
        .map_err(|_| unavailable())?
}

fn browser_id(header: &[u8]) -> Option<u32> {
    let id = header
        .strip_prefix(b"NAVAK-RENDER/1 ")?
        .strip_suffix(b"\n")?;
    if id.is_empty() || id[0] == b'0' || !id.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(id).ok()?.parse().ok()
}

async fn confirm_browser(
    job: &navak_win::Job,
    temp: &Path,
    nonce: &str,
    pid: u32,
) -> Result<PeerProcess, RpcError> {
    let peer = PeerProcess::open(pid).map_err(|_| unavailable())?;
    if !job.contains(&peer).map_err(|_| unavailable())? {
        return Err(unavailable());
    }
    tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(temp.join(format!("browser-{nonce}-{pid}.ack")))
        .await
        .map_err(|_| unavailable())?;
    Ok(peer)
}

#[derive(Deserialize)]
struct Image {
    ok: bool,
    mime: String,
    width: u32,
    height: u32,
    base64: String,
    index: Option<u16>,
    more: Option<bool>,
    pending_job_cleanup: Option<u32>,
}

fn image(response: &[u8], target: Target, pending: Option<u32>) -> Option<Rendered> {
    let Image {
        ok,
        mime,
        width,
        height,
        base64,
        index,
        more,
        pending_job_cleanup,
    } = serde_json::from_slice(response).ok()?;
    if pending_job_cleanup != pending {
        return None;
    }
    let (format, more) = match target {
        Target::Document {
            index: expected, ..
        } if index == Some(expected) && (width, height) == (768, 768) => {
            (Format::Png, more? && expected < u16::MAX)
        }
        Target::Diagram(format) if index.is_none() && more.is_none() => (format, false),
        _ => return None,
    };
    if !ok
        || !(1..=2048).contains(&width)
        || !(1..=2048).contains(&height)
        || width * height > 1_048_576
        || base64.len() > format.max_bytes().div_ceil(3) * 4
    {
        return None;
    }
    let bytes = STANDARD.decode(&base64).ok()?;
    if bytes.len() > format.max_bytes() {
        return None;
    }
    let valid = match format {
        Format::Svg => {
            mime == "image/svg+xml"
                && std::str::from_utf8(&bytes)
                    .is_ok_and(|svg| svg.starts_with("<svg") && svg.trim_end().ends_with("</svg>"))
        }
        Format::Png => {
            mime == "image/png"
                && bytes.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")
                && bytes.get(16..20) == Some(width.to_be_bytes().as_slice())
                && bytes.get(20..24) == Some(height.to_be_bytes().as_slice())
        }
    };
    valid.then_some(Rendered { base64, more })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_reply_requires_the_same_mask_used_to_prepare_its_source() {
        use crate::artifacts::{Prepared, execute};
        use crate::secrets::Masking;
        use navak_artifacts::{ArtifactKind, ArtifactStore, Limits};
        use navak_ipc::ArtifactLibraryRequest as Request;

        let root = tempfile::tempdir().unwrap();
        let store = ArtifactStore::open(root.path(), Limits::default()).unwrap();
        let marker = "newly-private-render-fixture";
        let document = store
            .create("Note", ArtifactKind::Markdown, marker, None)
            .unwrap();
        let chart = store
            .create(
                "Chart",
                ArtifactKind::Mermaid,
                &format!("graph LR\nA[{marker}]-->B"),
                None,
            )
            .unwrap();
        for request in [
            Request::RenderPage {
                id: document.id,
                version: 1,
                index: 0,
                theme: None,
            },
            Request::ExportDiagram {
                id: chart.id.clone(),
                version: 1,
                format: Format::Png,
            },
            Request::ExportDiagram {
                id: chart.id,
                version: 1,
                format: Format::Svg,
            },
        ] {
            let masking = Masking::detached();
            let stable = "scoped-render-fixture";
            let first = masking.known().scope(stable).unwrap();
            let prepare = || {
                let Prepared::Render {
                    id,
                    version,
                    target,
                    mask_generation,
                    ..
                } = execute(&store, &masking, request.clone()).unwrap()
                else {
                    panic!("expected a prepared image");
                };
                (id, version, target, mask_generation)
            };
            let (id, version, target, initial) = prepare();
            // The renderer's bytes are opaque at this boundary; the mask must be checked for every format.
            let release = |generation| {
                let output = Rendered {
                    base64: STANDARD.encode(marker),
                    more: false,
                };
                target.reply(id.clone(), version, output, generation, &masking)
            };
            let duplicate = masking.known().scope(stable).unwrap();
            assert!(release(initial).is_ok());
            drop(duplicate);
            masking.learn(stable);
            drop(first);
            let current = release(initial).unwrap();
            let (ArtifactLibraryReply::RenderedPage { base64, .. }
            | ArtifactLibraryReply::ExportDiagram { base64, .. }) = current
            else {
                panic!("expected an image reply");
            };
            assert_eq!(base64, STANDARD.encode(marker));

            // Start from the permanent set: dropping this temporary value restores the same matcher.
            let (_, _, _, before_change) = prepare();
            let transient = masking.known().scope(marker).unwrap();
            assert_eq!(
                release(before_change).unwrap_err().code,
                ErrorCode::Conflict
            );
            drop(transient);
            let stale = release(before_change).unwrap_err();
            assert_eq!(stale.code, ErrorCode::Conflict);
            assert!(!stale.message.contains(marker));
            let (_, _, _, after_change) = prepare();
            assert!(release(after_change).is_ok());
        }
    }

    #[test]
    fn renderer_requests_include_the_color_scheme_only_for_themed_document_pages() {
        use serde_json::json;
        let page = json!({"op":"page_png","page":"note","sha256":"digest","index":2});
        assert_eq!(
            Target::Document {
                index: 2,
                theme: None
            }
            .request("note", "digest"),
            page
        );
        for (theme, name) in [
            (ArtifactPageTheme::Light, "light"),
            (ArtifactPageTheme::Dark, "dark"),
        ] {
            let mut expected = page.clone();
            expected["theme"] = json!(name);
            assert_eq!(
                Target::Document {
                    index: 2,
                    theme: Some(theme)
                }
                .request("note", "digest"),
                expected
            );
        }
        for (format, op) in [(Format::Svg, "svg"), (Format::Png, "png")] {
            assert_eq!(
                Target::Diagram(format).request("chart", "digest"),
                json!({"op":op,"page":"chart","sha256":"digest"})
            );
        }
    }

    #[test]
    fn output_must_match_the_chosen_format_and_dimensions() {
        let image = |response: &[u8], target| super::image(response, target, None);
        let svg = STANDARD.encode(b"<svg></svg>");
        let frame = |mime: &str, width: u32, height: u32| {
            serde_json::to_vec(&serde_json::json!({"ok":true, "mime":mime,"width":width,"height":height,"base64":svg})).unwrap()
        };
        assert_eq!(
            image(
                &frame("image/svg+xml", 10, 20),
                Target::Diagram(Format::Svg)
            )
            .map(|v| v.base64),
            Some(svg.clone())
        );
        assert!(image(&frame("image/png", 10, 20), Target::Diagram(Format::Png)).is_none());
        assert!(
            image(
                &frame("image/svg+xml", 2048, 2048),
                Target::Diagram(Format::Svg)
            )
            .is_none()
        );
        assert!(image(&frame("image/png", 10, 20), Target::Diagram(Format::Svg)).is_none());
        assert!(
            image(
                &frame("image/svg+xml", 768, 768),
                Target::Document {
                    index: 0,
                    theme: None
                }
            )
            .is_none()
        );
    }

    #[test]
    fn pending_image_must_match_the_browser_pinned_in_the_renderer_job() {
        let target = Target::Diagram(Format::Svg);
        let mut frame = serde_json::json!({"ok":true,"width":1,"height":1,
            "mime":"image/svg+xml","base64":STANDARD.encode(b"<svg></svg>"),"pending_job_cleanup":17});
        let bytes = serde_json::to_vec(&frame).unwrap();
        assert!(image(&bytes, target, None).is_none());
        assert!(image(&bytes, target, Some(18)).is_none());
        assert!(image(&bytes, target, Some(17)).is_some());
        frame.as_object_mut().unwrap().remove("pending_job_cleanup");
        assert!(image(&serde_json::to_vec(&frame).unwrap(), target, Some(17)).is_none());
        assert_eq!(browser_id(b"NAVAK-RENDER/1 17\n"), Some(17));
        for header in [
            b"NAVAK-RENDER/1 0\n".as_slice(),
            b"NAVAK-RENDER/1 +17\n",
            b"NAVAK-RENDER/1 17",
            b"NAVAK-RENDER/2 17\n",
            b"NAVAK-RENDER/1 98765432100\n",
        ] {
            assert!(browser_id(header).is_none());
        }
    }

    #[tokio::test]
    async fn a_process_outside_the_render_job_never_receives_a_confirmation() {
        let job = navak_win::Job::new().unwrap();
        let dir = tempfile::tempdir().unwrap();
        assert!(
            confirm_browser(&job, dir.path(), "fixture", std::process::id())
                .await
                .is_err()
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
